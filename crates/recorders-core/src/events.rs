use std::{collections::VecDeque, sync::Mutex};

use futures_lite::future::or;

use crate::{CancelToken, Event, RecorderError, Result, cancel::cancelled, lock};

const CAPACITY: usize = 256;

#[derive(Default)]
struct State {
    waiting: VecDeque<Event>,
    missed: u64,
    ended: Option<String>,
}

/// The events of one connection, bounded so that a slow reader costs no memory.
#[derive(Default)]
pub(crate) struct EventQueue {
    state: Mutex<State>,
    changed: event_listener::Event,
}

impl EventQueue {
    pub(crate) fn push(&self, event: Event) {
        {
            let mut state = lock(&self.state);
            let is_progress = |event: &Event| matches!(event, Event::DownloadProgress { .. });
            if is_progress(&event) && state.waiting.back().is_some_and(is_progress) {
                state.waiting.pop_back();
            }
            if state.waiting.len() == CAPACITY {
                state.waiting.pop_front();
                state.missed += 1;
            }
            state.waiting.push_back(event);
        }
        // Not one: that wakes nobody while an earlier wake-up is still on its way.
        self.changed.notify(usize::MAX);
    }

    pub(crate) fn end(&self, reason: String) {
        lock(&self.state).ended = Some(reason);
        self.changed.notify(usize::MAX);
    }

    pub(crate) async fn next(&self, cancel: Option<&CancelToken>) -> Result<Event> {
        let next = async {
            loop {
                let changed = self.changed.listen();
                if let Some(result) = self.take() {
                    return result;
                }
                changed.await;
            }
        };
        or(next, async {
            cancelled(cancel).await;
            Err(RecorderError::Cancelled)
        })
        .await
    }

    fn take(&self) -> Option<Result<Event>> {
        let mut state = lock(&self.state);
        if state.missed > 0 {
            let count = std::mem::take(&mut state.missed);
            return Some(Ok(Event::Missed { count }));
        }
        if let Some(event) = state.waiting.pop_front() {
            return Some(Ok(event));
        }
        let reason = state.ended.clone()?;
        Some(Err(RecorderError::Disconnected { reason }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Battery, Phase};
    use futures_lite::future::block_on;

    #[test]
    fn a_slow_reader_learns_how_much_it_missed_and_sees_the_latest_progress() {
        let queue = EventQueue::default();
        for bytes in 0..1000 {
            queue.push(Event::DownloadProgress {
                id: "a".into(),
                bytes,
                total_bytes: 1000,
            });
        }
        assert!(matches!(
            block_on(queue.next(None)),
            Ok(Event::DownloadProgress { bytes: 999, .. })
        ));

        for percent in 0..=99 {
            for _ in 0..3 {
                let battery = Battery {
                    percent,
                    charging: None,
                };
                queue.push(Event::BatteryChanged { battery });
            }
        }
        queue.push(Event::PhaseChanged { phase: Phase::Idle });
        queue.end("gone".into());
        assert_eq!(block_on(queue.next(None)), Ok(Event::Missed { count: 45 }));
        for _ in 0..255 {
            assert!(block_on(queue.next(None)).is_ok());
        }
        assert_eq!(
            block_on(queue.next(None)),
            Ok(Event::PhaseChanged { phase: Phase::Idle })
        );
        assert!(matches!(
            block_on(queue.next(None)),
            Err(RecorderError::Disconnected { .. })
        ));
    }
}
