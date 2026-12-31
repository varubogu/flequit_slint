//! Running work in the background and waiting.
//!
//! The UI starts its background work through a [`Handle`] instead of a Tokio
//! runtime: a browser has neither threads nor a Tokio runtime, only the page's
//! event loop. The same goes for the clock behind [`sleep`] and [`Instant`].
//!
//! The channels and locks of `tokio::sync` depend on neither and stay in use
//! everywhere.
//!
//! In a browser everything shares one thread, so background work there must not
//! block either.

use std::future::Future;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

pub use crate::platform::runtime::{Handle, Instant, TaskHandle, sleep};

/// The time given to [`timeout`] ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the time ran out")]
pub struct Elapsed;

/// Waits for `future`, at most for `limit`; then the future is dropped.
pub async fn timeout<F: Future>(limit: Duration, future: F) -> Result<F::Output, Elapsed> {
    let mut future = pin!(future);
    let mut limit = pin!(sleep(limit));
    std::future::poll_fn(|context| {
        if let Poll::Ready(output) = future.as_mut().poll(context) {
            return Poll::Ready(Ok(output));
        }
        limit.as_mut().poll(context).map(|()| Err(Elapsed))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_timeout_gives_the_result_or_gives_up() {
        let second = Duration::from_secs(1);
        assert_eq!(timeout(second, async { 7 }).await, Ok(7));
        let never = std::future::pending::<()>();
        assert_eq!(timeout(Duration::from_millis(1), never).await, Err(Elapsed));
    }

    #[tokio::test]
    async fn an_aborted_task_stops_and_others_go_on() {
        let handle = Handle::from(tokio::runtime::Handle::current());
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let aborted = sender.clone();
        let task = handle.spawn(async move {
            std::future::pending::<()>().await;
            let _ = aborted.send("aborted");
        });
        task.abort();
        handle.spawn(async move {
            let _ = sender.send("kept");
        });
        assert_eq!(receiver.recv().await, Some("kept"));
        assert_eq!(receiver.recv().await, None);
    }
}
