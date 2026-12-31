//! Background work on the application's Tokio runtime.

use std::future::Future;
use std::time::Duration;

pub use std::time::Instant;

/// Starts background work.
#[derive(Debug, Clone)]
pub struct Handle(tokio::runtime::Handle);

impl From<tokio::runtime::Handle> for Handle {
    fn from(runtime: tokio::runtime::Handle) -> Self {
        Self(runtime)
    }
}

impl Handle {
    /// Runs `future` in the background. Dropping the returned handle does not stop it.
    pub fn spawn<F>(&self, future: F) -> TaskHandle
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        TaskHandle(self.0.spawn(future).abort_handle())
    }
}

/// A piece of background work.
#[derive(Debug, Clone)]
pub struct TaskHandle(tokio::task::AbortHandle);

impl TaskHandle {
    /// Stops the work where it next waits.
    pub fn abort(&self) {
        self.0.abort();
    }
}

/// Waits for `duration`.
pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}
