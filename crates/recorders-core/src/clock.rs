use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
    time::{Duration, Instant},
};

use crate::lock;

/// The steady clock that every wait of a connection uses.
pub trait Clock: Send + Sync {
    /// The time since an arbitrary starting point.
    fn now(&self) -> Duration;

    /// Completes when [`now`](Self::now) reaches `deadline`.
    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// Real time. Its timers need no async runtime.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let timer = self
            .0
            .checked_add(deadline)
            .map_or_else(async_io::Timer::never, async_io::Timer::at);
        Box::pin(async move {
            timer.await;
        })
    }
}

#[derive(Default)]
struct Manual {
    now: Duration,
    next_id: u64,
    sleepers: BTreeMap<(Duration, u64), Waker>,
}

/// Simulated time for tests. It stands still while anything else can run, then
/// jumps to the earliest deadline.
///
/// Time does not wait for other threads or sockets, so simulate the link on
/// the same clock.
#[derive(Clone, Default)]
pub struct ManualClock(Arc<Mutex<Manual>>);

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        lock(&self.0).now
    }

    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(Sleep {
            clock: self.0.clone(),
            deadline,
            id: None,
        })
    }
}

struct Sleep {
    clock: Arc<Mutex<Manual>>,
    deadline: Duration,
    id: Option<u64>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<()> {
        let clock = self.clock.clone();
        let mut state = lock(&clock);
        if state.now >= self.deadline {
            return Poll::Ready(());
        }
        // The first poll only registers, so everything else gets a turn.
        let first = self.id.is_none();
        let id = *self.id.get_or_insert_with(|| {
            state.next_id += 1;
            state.next_id
        });
        let key = (self.deadline, id);
        state.sleepers.insert(key, cx.waker().clone());
        if first {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if state.sleepers.keys().next() != Some(&key) {
            return Poll::Pending;
        }
        state.now = self.deadline;
        Poll::Ready(())
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        let next = {
            let mut state = lock(&self.clock);
            state.sleepers.remove(&(self.deadline, id));
            state.sleepers.values().next().cloned()
        };
        if let Some(next) = next {
            next.wake();
        }
    }
}
