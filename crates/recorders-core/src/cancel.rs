use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use event_listener::Event;

/// Cancels a call from outside.
///
/// Rust and Kotlin do not need it: dropping the future or cancelling the
/// coroutine has the same effect. UniFFI does not forward the cancellation of
/// a Swift `Task`, so Swift calls through `with_cancel` and cancels the token
/// from `withTaskCancellationHandler`. `swift/RecordersCancellation.swift` in
/// this crate does that.
///
/// A token stays cancelled. Create one for each call.
#[derive(Debug, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct CancelToken {
    cancelled: AtomicBool,
    changed: Event,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl CancelToken {
    /// Creates a token that is not cancelled.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Asks the call to stop. The call still returns, after it left the
    /// recorder in a usable state.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.changed.notify(usize::MAX);
    }

    /// Reports whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Completes when `token` is cancelled, and never without a token.
pub(crate) async fn cancelled(token: Option<&CancelToken>) {
    let Some(token) = token else {
        return std::future::pending().await;
    };
    loop {
        let changed = token.changed.listen();
        if token.is_cancelled() {
            return;
        }
        changed.await;
    }
}
