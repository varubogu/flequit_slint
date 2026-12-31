//! Background work on the event loop of the page.

use std::future::Future;
use std::time::Duration;

use futures_util::future::{AbortHandle, abortable};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;

pub use web_time::Instant;

#[wasm_bindgen]
unsafe extern "C" {
    #[wasm_bindgen(js_name = setTimeout)]
    fn set_timeout(callback: &JsValue, milliseconds: i32) -> JsValue;
}

/// Starts background work.
#[derive(Debug, Clone, Default)]
pub struct Handle(());

impl Handle {
    /// Runs `future` in the background. Dropping the returned handle does not stop it.
    ///
    /// Asks for `Send` although nothing leaves the thread, so that code that
    /// builds here builds for the other platforms as well.
    pub fn spawn<F>(&self, future: F) -> TaskHandle
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let (future, abort) = abortable(future);
        wasm_bindgen_futures::spawn_local(async move {
            // Whether it finished or was aborted, nobody waits for it.
            let _ = future.await;
        });
        TaskHandle(abort)
    }
}

/// A piece of background work.
#[derive(Debug, Clone)]
pub struct TaskHandle(AbortHandle);

impl TaskHandle {
    /// Stops the work where it next waits.
    pub fn abort(&self) {
        self.0.abort();
    }
}

/// Waits for `duration`.
pub async fn sleep(duration: Duration) {
    // `setTimeout` takes no more than an `i32`, about 24 days.
    let mut left = duration.as_millis();
    loop {
        let part = i32::try_from(left).unwrap_or(i32::MAX);
        let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
        // The receiver alone is held while waiting: the callback is not `Send`.
        set_timeout(
            &Closure::once_into_js(move || {
                let _ = sender.send(());
            }),
            part,
        );
        let _ = receiver.await;
        left -= part as u128;
        if left == 0 {
            return;
        }
    }
}
