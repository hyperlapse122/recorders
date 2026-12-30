use std::{
    any::Any,
    collections::VecDeque,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use event_listener::Event;
use futures_channel::oneshot;
use futures_lite::future::or;

use crate::{
    CancelToken, Clock, Context, DeviceDriver, DiscoveredRecorder, IfUnregistered, Operation,
    Recorder, RecorderError, Result, Session, cancel::cancelled, client::Lease, events::EventQueue,
    lock, operation::Stop,
};

/// How long a call may keep running after the application disconnected.
const CLOSE_LIMIT: Duration = Duration::from_secs(15);

/// How a call shares the connection with other calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    /// Short. It waits for its turn and then runs to its end, whatever its
    /// caller does.
    Command,
    /// Long. The driver stops it when its caller cancels. Until then, other
    /// calls fail with [`RecorderError::Busy`].
    Transfer,
}

/// What a finished job leaves for the worker.
pub(crate) struct Finished {
    /// The reason when the connection ends.
    pub(crate) fatal: Option<String>,
    /// Answers the caller. It runs after the connection is free again.
    pub(crate) reply: Box<dyn FnOnce()>,
}

type Run = Box<
    dyn for<'a> FnOnce(
            &'a mut dyn Session,
            &'a Context,
            &'a Operation,
        ) -> Pin<Box<dyn Future<Output = Finished> + 'a>>
        + Send,
>;

pub(crate) struct Job {
    operation: Arc<Operation>,
    load: Load,
    run: Run,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    active: Option<(Arc<Operation>, Load)>,
    listening: Option<Arc<Operation>>,
    closing: bool,
    ended: Option<String>,
}

/// What callers and the connection's thread share.
#[derive(Default)]
pub(crate) struct Shared {
    state: Mutex<State>,
    changed: Event,
    pub(crate) events: Arc<EventQueue>,
}

impl Shared {
    fn submit(&self, job: Job) -> Result<()> {
        let mut state = lock(&self.state);
        if let Some(reason) = &state.ended {
            return Err(RecorderError::Disconnected {
                reason: reason.clone(),
            });
        }
        if state.closing {
            return Err(Stop::Closing.error());
        }
        let queued = state.queue.iter().map(|job| (&job.operation, job.load));
        let active = state
            .active
            .iter()
            .map(|(operation, load)| (operation, *load));
        if queued
            .chain(active)
            .any(|(operation, load)| load == Load::Transfer && !operation.is_stopped())
        {
            return Err(RecorderError::Busy);
        }
        state.queue.push_back(job);
        let listening = state.listening.clone();
        drop(state);
        if let Some(listening) = listening {
            listening.stop(Stop::Cancelled);
        }
        self.changed.notify(usize::MAX);
        Ok(())
    }

    /// Cancels one call: removes it from the queue, or asks its driver to stop.
    fn cancel(&self, operation: &Arc<Operation>) {
        operation.stop(Stop::Cancelled);
        let mut state = lock(&self.state);
        let position = state
            .queue
            .iter()
            .position(|job| Arc::ptr_eq(&job.operation, operation));
        let removed = position.and_then(|index| state.queue.remove(index));
        // Dropping the job wakes its caller, which may run at once.
        drop(state);
        drop(removed);
    }

    /// Asks the connection to end. Does not wait.
    pub(crate) fn close(&self) {
        let mut state = lock(&self.state);
        state.closing = true;
        let queue = std::mem::take(&mut state.queue);
        let running = state
            .active
            .as_ref()
            .map(|(operation, _)| operation.clone());
        let listening = state.listening.clone();
        drop(state);
        let queued = queue.iter().map(|job| &job.operation);
        for operation in queued.chain(&running).chain(&listening) {
            operation.stop(Stop::Closing);
        }
        drop(queue);
        self.changed.notify(usize::MAX);
    }

    /// Waits for the end of the connection, and returns its reason.
    pub(crate) async fn ended(&self) -> String {
        self.when(|state| state.ended.clone()).await
    }

    async fn when<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> T {
        loop {
            let changed = self.changed.listen();
            if let Some(value) = ready(&mut lock(&self.state)) {
                return value;
            }
            changed.await;
        }
    }

    fn end(&self, reason: String) {
        let mut state = lock(&self.state);
        state.ended = Some(reason.clone());
        state.active = None;
        let queue = std::mem::take(&mut state.queue);
        drop(state);
        drop(queue);
        self.events.end(reason);
        self.changed.notify(usize::MAX);
    }

    /// Runs `call` on the connection's thread and waits for its result.
    pub(crate) async fn call<T: Send + 'static>(
        self: &Arc<Self>,
        load: Load,
        cancel: Option<Arc<CancelToken>>,
        call: impl AsyncFnOnce(&mut dyn Session, &Context, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let operation = Arc::new(Operation::new(cancel.clone()));
        let (sender, receiver) = oneshot::channel();
        self.submit(Job {
            operation: operation.clone(),
            load,
            run: Box::new(move |session, context, operation| {
                Box::pin(async move {
                    let result = call(session, context, operation).await;
                    context.leave().await;
                    let fatal = result
                        .as_ref()
                        .err()
                        .filter(|error| error.ends_connection())
                        .map(ToString::to_string);
                    let reply = Box::new(move || {
                        // The caller may be gone.
                        let _ = sender.send(result);
                    });
                    Finished { fatal, reply }
                })
            }),
        })?;
        let shared = self.clone();
        let stop = {
            let operation = operation.clone();
            move || shared.cancel(&operation)
        };
        answer(receiver, self, &operation, cancel, stop).await
    }
}

/// Runs `stop` when it is dropped.
struct OnDrop<F: Fn()>(F);

impl<F: Fn()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Waits for an answer. Calls `stop` when the token is cancelled, and then
/// keeps waiting, or when this future is dropped.
async fn answer<T>(
    receiver: oneshot::Receiver<Result<T>>,
    shared: &Shared,
    operation: &Operation,
    cancel: Option<Arc<CancelToken>>,
    stop: impl Fn(),
) -> Result<T> {
    let stop = OnDrop(stop);
    let answer = or(receiver, async {
        cancelled(cancel.as_deref()).await;
        (stop.0)();
        std::future::pending().await
    })
    .await;
    if let Ok(answer) = answer {
        return answer;
    }
    // The operation went away: withdrawn, or lost with the connection.
    if !operation.is_committed() {
        operation.check()?;
    }
    let reason = shared.ended().await;
    Err(if operation.is_committed() {
        RecorderError::UnknownOutcome
    } else {
        RecorderError::Disconnected { reason }
    })
}

/// Everything that a new connection needs.
pub(crate) struct Connect {
    pub(crate) driver: Arc<dyn DeviceDriver>,
    pub(crate) context: Context,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) recorder: DiscoveredRecorder,
    pub(crate) if_unregistered: IfUnregistered,
    pub(crate) lease: Option<Lease>,
}

impl Connect {
    /// Starts the connection's thread and waits until the driver connected.
    pub(crate) async fn start(self, cancel: Option<Arc<CancelToken>>) -> Result<Arc<Recorder>> {
        let operation = Arc::new(Operation::new(cancel.clone()));
        let shared = self.shared.clone();
        let (sender, receiver) = oneshot::channel();
        let connecting = operation.clone();
        std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || self.work(&connecting, sender))
            .map_err(|error| RecorderError::Platform {
                reason: error.to_string(),
            })?;
        answer(receiver, &shared, &operation, cancel, || {
            operation.stop(Stop::Cancelled);
        })
        .await
    }

    fn work(mut self, connecting: &Operation, connected: oneshot::Sender<Result<Arc<Recorder>>>) {
        let run = catch_unwind(AssertUnwindSafe(|| {
            async_io::block_on(self.run(connecting, connected))
        }));
        let (reason, reply) = run.unwrap_or_else(|_| ("the driver panicked".into(), None));
        // Also after a panic: free the peripheral and the network.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            async_io::block_on(async {
                self.context.leave().await;
                self.context.close().await;
            });
        }));
        // Before anyone learns about the end, so that they can connect again.
        self.lease = None;
        self.shared.end(reason);
        if let Some(reply) = reply {
            reply();
        }
    }

    /// Returns why the connection ended, and the answer that waits for the end.
    async fn run(
        &self,
        connecting: &Operation,
        connected: oneshot::Sender<Result<Arc<Recorder>>>,
    ) -> (String, Option<Box<dyn FnOnce()>>) {
        let session = self
            .driver
            .connect(
                self.context.clone(),
                self.recorder.clone(),
                self.if_unregistered,
                connecting,
            )
            .await;
        let mut session = match session {
            Ok(session) => session,
            Err(error) => {
                let reason = error.to_string();
                let reply = Box::new(move || {
                    let _ = connected.send(Err(error));
                });
                return (reason, Some(reply));
            }
        };
        let session_type = (&*session as &dyn Any).type_id();
        // Dropping an unwanted recorder closes the connection.
        let _ = connected.send(Ok(Arc::new(Recorder::new(
            self.shared.clone(),
            &self.recorder,
            session_type,
        ))));

        let mut may_listen = true;
        loop {
            let step = self
                .shared
                .when(|state| {
                    if state.closing {
                        return Some(Step::Close);
                    }
                    if let Some(job) = state.queue.pop_front() {
                        if !job.operation.begin(job.load) {
                            return Some(Step::Skip(job));
                        }
                        state.active = Some((job.operation.clone(), job.load));
                        return Some(Step::Run(job));
                    }
                    may_listen.then(|| {
                        let operation = Arc::<Operation>::default();
                        state.listening = Some(operation.clone());
                        Step::Listen(operation)
                    })
                })
                .await;
            match step {
                Step::Close => return ("the application disconnected".into(), None),
                Step::Skip(job) => drop(job),
                Step::Run(job) => {
                    let run = (job.run)(&mut *session, &self.context, &job.operation);
                    let Some(finished) = self.unless_closed(run).await else {
                        return ("the driver did not stop in time".into(), None);
                    };
                    if let Some(reason) = finished.fatal {
                        return (reason, Some(finished.reply));
                    }
                    lock(&self.shared.state).active = None;
                    (finished.reply)();
                    may_listen = true;
                }
                Step::Listen(operation) => {
                    let listened = self.unless_closed(session.listen(&operation)).await;
                    lock(&self.shared.state).listening = None;
                    match listened {
                        None => return ("the driver did not stop in time".into(), None),
                        Some(Err(error)) if error.ends_connection() => {
                            return (error.to_string(), None);
                        }
                        _ if operation.is_stopped() => {}
                        Some(Ok(())) => may_listen = false,
                        Some(Err(error)) => return (error.to_string(), None),
                    }
                }
            }
        }
    }

    /// Gives up on `future` when it outlives the connection for too long.
    async fn unless_closed<T>(&self, future: impl Future<Output = T>) -> Option<T> {
        or(async { Some(future.await) }, async {
            self.shared.when(|state| state.closing.then_some(())).await;
            let limit = self.clock.now() + CLOSE_LIMIT;
            self.clock.sleep_until(limit).await;
            None
        })
        .await
    }
}

enum Step {
    Close,
    /// Its caller cancelled it before it started.
    Skip(Job),
    Run(Job),
    Listen(Arc<Operation>),
}
