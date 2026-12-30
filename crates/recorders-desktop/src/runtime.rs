//! The async runtime that this crate owns. The core polls from threads without
//! one, and drops a future to cancel it.

use std::{convert::Infallible, future::Future, sync::LazyLock};

use tokio::{
    runtime::{Builder, Handle, Runtime},
    sync::oneshot,
};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("recorders-desktop")
        .enable_all()
        .build()
        .expect("the operating system starts threads")
});

pub(crate) fn handle() -> &'static Handle {
    RUNTIME.handle()
}

/// Runs `future` to its end, also when the returned future is dropped.
pub(crate) async fn finish<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
) -> T {
    match handle().spawn(future).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// Asks a task to stop when it is dropped.
pub(crate) type Stop = oneshot::Sender<Infallible>;
/// Completes after its [`Stop`] was dropped. Do not poll it again after that.
pub(crate) type Stopped = oneshot::Receiver<Infallible>;

pub(crate) fn stop() -> (Stop, Stopped) {
    oneshot::channel()
}
