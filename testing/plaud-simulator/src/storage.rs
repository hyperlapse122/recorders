//! Recordings and their encrypted files.

use std::{sync::Arc, time::Duration};

use recorders_plaud::testing::{HEADER, Seal, silence};
use rsa::PublicKey;

const PACKET: Duration = Duration::from_millis(20);
/// As in the files of a Note Pro.
const PACKETS_PER_PAGE: usize = 18;

fn seal(account: &str, key: &PublicKey) -> Option<Seal> {
    Seal::new(account, key, crate::random(), crate::random(), (0, 0)).ok()
}

fn packets(duration: Duration) -> usize {
    (duration.as_millis() / PACKET.as_millis()) as usize
}

/// A finished recording. Its file appears when somebody asks for it.
pub(crate) struct Stored {
    duration: Duration,
    file: Option<Arc<Vec<u8>>>,
}

impl Stored {
    pub(crate) fn new(duration: Duration) -> Self {
        let file = None;
        Self { duration, file }
    }

    pub(crate) fn file(&mut self, account: &str, key: &PublicKey) -> Arc<Vec<u8>> {
        let create = || {
            let audio = silence(packets(self.duration));
            let file = seal(account, key).and_then(|seal| seal.seal(&audio).ok());
            Arc::new(file.unwrap_or_default())
        };
        self.file.get_or_insert_with(create).clone()
    }
}

/// The recording that runs or is paused.
pub(crate) struct Active {
    pub(crate) id: u32,
    recorded: Duration,
    /// Since when it runs. `None` while it is paused.
    since: Option<Duration>,
    seal: Option<Seal>,
    /// The complete pages so far, and their number.
    written: (usize, Arc<Vec<u8>>),
}

impl Active {
    pub(crate) fn new(id: u32, now: Duration) -> Self {
        Self {
            id,
            recorded: Duration::ZERO,
            since: Some(now),
            seal: None,
            written: Default::default(),
        }
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.since.is_none()
    }

    pub(crate) fn duration(&self, now: Duration) -> Duration {
        let running = self.since.map(|since| now.saturating_sub(since));
        self.recorded + running.unwrap_or_default()
    }

    pub(crate) fn pause(&mut self, now: Duration) {
        self.recorded = self.duration(now);
        self.since = None;
    }

    pub(crate) fn resume(&mut self, now: Duration) {
        self.since = Some(now);
    }

    /// When its next page is complete.
    pub(crate) fn next_page(&self, now: Duration) -> Option<Duration> {
        self.since?;
        let page = PACKET * PACKETS_PER_PAGE as u32;
        let into = self.duration(now).as_millis() % page.as_millis();
        Some(now + page - Duration::from_millis(into as u64))
    }

    /// The part of the file that no longer changes: every page but the last.
    pub(crate) fn file(&mut self, account: &str, key: &PublicKey, now: Duration) -> Arc<Vec<u8>> {
        let duration = self.duration(now);
        if self.seal.is_none() {
            self.seal = seal(account, key);
        }
        let pages = packets(duration) / PACKETS_PER_PAGE;
        if self.written.0 == pages && !self.written.1.is_empty() {
            return self.written.1.clone();
        }
        // One more page, so that no page before it has the flag of the last.
        let audio = silence((pages + 1) * PACKETS_PER_PAGE);
        let last = silence(PACKETS_PER_PAGE).len() - silence_header();
        let seal = self.seal.as_ref();
        let mut file = seal
            .and_then(|seal| seal.seal(&audio).ok())
            .unwrap_or_default();
        file.truncate(HEADER + audio.len() - last);
        self.written = (pages, Arc::new(file));
        self.written.1.clone()
    }

    pub(crate) fn finish(self, now: Duration) -> Stored {
        let duration = self.duration(now);
        let audio = silence(packets(duration));
        let file = self.seal.and_then(|seal| seal.seal(&audio).ok());
        let file = file.map(Arc::new);
        Stored { duration, file }
    }
}

/// The size of the pages before the audio.
fn silence_header() -> usize {
    let (one, two) = (silence(1).len(), silence(2).len());
    // One page more packet adds its data and one byte of lacing.
    one - (two - one) - 27
}
