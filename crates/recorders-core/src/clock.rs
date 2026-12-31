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
    /// Counts the sleepers that came and went.
    changes: u64,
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
            seen: 0,
        })
    }
}

struct Sleep {
    clock: Arc<Mutex<Manual>>,
    deadline: Duration,
    id: Option<u64>,
    /// `Manual::changes` at the last poll.
    seen: u64,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<()> {
        let clock = self.clock.clone();
        let mut state = lock(&clock);
        if state.now >= self.deadline {
            return Poll::Ready(());
        }
        let id = *self.id.get_or_insert_with(|| {
            state.next_id += 1;
            state.changes += 1;
            state.next_id
        });
        let key = (self.deadline, id);
        state.sleepers.insert(key, cx.waker().clone());
        if state.sleepers.keys().next() != Some(&key) {
            return Poll::Pending;
        }
        // Everything else gets a turn first, because it may register an earlier
        // deadline. That also holds for a sleeper that outlived the last one.
        if self.seen != state.changes {
            self.seen = state.changes;
            cx.waker().wake_by_ref();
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
            state.changes += 1;
            state.sleepers.values().next().cloned()
        };
        if let Some(next) = next {
            next.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::{block_on, or};

    #[test]
    fn a_sleeper_that_outlives_another_does_not_overtake_the_next_one() {
        let clock = ManualClock::default();
        let seconds = Duration::from_secs;
        block_on(async {
            let mut long = clock.sleep_until(seconds(10));
            for second in 1..10 {
                or(&mut long, clock.sleep_until(seconds(second))).await;
                assert_eq!(clock.now(), seconds(second));
            }
            long.await;
        });
        assert_eq!(clock.now(), seconds(10));
    }
}
