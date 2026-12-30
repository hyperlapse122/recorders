use std::{
    collections::VecDeque,
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use event_listener::Event;
use recorders_core::{RecorderError, Result};

/// About a minute of audio. A notification usually has two packets of 20 ms.
const CAPACITY: usize = 1500;

/// What [`GensparkRecorder::next_audio`](crate::GensparkRecorder::next_audio)
/// returns.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum GensparkAudio {
    /// Opus packets in order, 20 ms each.
    Packets {
        /// The packets of one notification.
        packets: Vec<Vec<u8>>,
    },
    /// Audio before this point is lost, because the application read too
    /// slowly or a message was damaged. The stored recording is complete.
    Missed,
    /// The recorder said that it records, but no audio arrives. It may still
    /// record.
    Silent,
    /// The recording ended. What follows belongs to another one.
    Ended,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<GensparkAudio>,
    closed: bool,
}

/// The live audio of one connection.
#[derive(Default)]
pub(crate) struct Live {
    state: Mutex<State>,
    changed: Event,
}

impl Live {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, audio: GensparkAudio) {
        {
            let mut state = self.state();
            if state.waiting.len() == CAPACITY {
                state.waiting.pop_front();
                if let Some(oldest) = state.waiting.front_mut() {
                    *oldest = GensparkAudio::Missed;
                }
            }
            state.waiting.push_back(audio);
        }
        self.changed.notify(usize::MAX);
    }

    pub(crate) async fn next(&self) -> Result<GensparkAudio> {
        loop {
            let changed = self.changed.listen();
            {
                let mut state = self.state();
                if let Some(audio) = state.waiting.pop_front() {
                    return Ok(audio);
                }
                if state.closed {
                    return Err(RecorderError::Disconnected {
                        reason: "the connection ended".into(),
                    });
                }
            }
            changed.await;
        }
    }
}

/// The session's end. Readers learn that the connection is over when it drops.
#[derive(Default)]
pub(crate) struct LiveSource(Arc<Live>);

impl LiveSource {
    pub(crate) fn reader(&self) -> Arc<Live> {
        self.0.clone()
    }
}

impl Deref for LiveSource {
    type Target = Live;

    fn deref(&self) -> &Live {
        &self.0
    }
}

impl Drop for LiveSource {
    fn drop(&mut self) {
        self.0.state().closed = true;
        self.0.changed.notify(usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;

    #[test]
    fn a_slow_reader_sees_that_the_start_is_missing() {
        let source = LiveSource::default();
        let packet = |number: usize| GensparkAudio::Packets {
            packets: vec![number.to_le_bytes().to_vec()],
        };
        for number in 0..CAPACITY + 10 {
            source.push(packet(number));
        }
        let reader = source.reader();
        drop(source);
        assert_eq!(block_on(reader.next()), Ok(GensparkAudio::Missed));
        assert_eq!(block_on(reader.next()), Ok(packet(11)));
        for number in 12..CAPACITY + 10 {
            assert_eq!(block_on(reader.next()), Ok(packet(number)));
        }
        assert!(matches!(
            block_on(reader.next()),
            Err(RecorderError::Disconnected { .. })
        ));
    }
}
