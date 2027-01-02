use std::{collections::VecDeque, fs, path::PathBuf};

use crate::{Context, Partial, RecorderError, Recording, Result, copy::remove};

/// The recordings that one download call still has to transfer, in order.
///
/// A driver asks for the [`current`](Self::current) one, fills its file, and
/// calls [`finish`](Self::finish), until none is left. Only one file is open at
/// a time. See [`Session::fetch_all`](crate::Session::fetch_all).
pub struct FetchQueue {
    context: Context,
    waiting: VecDeque<Waiting>,
    /// The file of the first one that waits.
    open: Option<Partial>,
    failed: Vec<(usize, RecorderError)>,
}

struct Waiting {
    index: usize,
    recording: Recording,
    path: PathBuf,
}

impl FetchQueue {
    pub(crate) fn new(context: Context) -> Self {
        Self {
            context,
            waiting: VecDeque::new(),
            open: None,
            failed: Vec::new(),
        }
    }

    /// `index` names the recording in the result of [`close`](Self::close).
    pub(crate) fn push(&mut self, index: usize, recording: Recording, path: PathBuf) {
        self.waiting.push_back(Waiting {
            index,
            recording,
            path,
        });
    }

    /// The recording to transfer now, and its file, which lacks at least one
    /// byte. Returns the same one until it is complete or [finished](Self::finish).
    pub fn current(&mut self) -> Option<(&Recording, &mut Partial)> {
        while self.open.as_ref().is_none_or(Partial::is_complete) {
            if self.open.is_some() {
                let closed = self.close_file();
                self.settle(closed);
            }
            let next = self.waiting.front()?;
            match Partial::open(self.context.clone(), &next.path, &next.recording) {
                Ok(partial) => self.open = Some(partial),
                Err(error) => self.settle(Err(error)),
            }
        }
        Some((&self.waiting.front()?.recording, self.open.as_mut()?))
    }

    /// Ends the current recording and moves on to the next one.
    ///
    /// A failure belongs to this recording alone, and the others go on. The
    /// exceptions are a cancellation and the end of the connection. This method
    /// returns them, and the driver must then return them too.
    pub fn finish(&mut self, result: Result<()>) -> Result<()> {
        let is_complete = self.open.as_ref().is_some_and(Partial::is_complete);
        let closed = self.close_file();
        match result {
            Err(error) if error.stops_download() => return Err(error),
            result => self.settle(closed.and(result).and_then(|()| {
                if is_complete {
                    Ok(())
                } else {
                    Err(incomplete())
                }
            })),
        }
        Ok(())
    }

    /// The bytes that are missing in all files together.
    pub fn remaining_bytes(&self) -> u64 {
        let missing = |waiting: &Waiting| {
            let bytes = waiting.recording.bytes;
            let stored = fs::metadata(&waiting.path).map_or(0, |file| file.len());
            // A file that is too long starts over.
            bytes.checked_sub(stored).unwrap_or(bytes)
        };
        self.waiting.iter().map(missing).sum()
    }

    /// Closes the files, and returns the recordings that failed.
    pub(crate) fn close(mut self) -> Result<Vec<(usize, RecorderError)>> {
        self.close_file()?;
        let left = std::mem::take(&mut self.waiting);
        let left = left.into_iter().map(|left| (left.index, incomplete()));
        self.failed.extend(left);
        Ok(self.failed)
    }

    fn close_file(&mut self) -> Result<()> {
        if let (Some(partial), Some(waiting)) = (self.open.take(), self.waiting.front())
            && !partial.close()?
        {
            remove(&waiting.path)?;
        }
        Ok(())
    }

    fn settle(&mut self, result: Result<()>) {
        if let (Some(waiting), Err(error)) = (self.waiting.pop_front(), result) {
            self.failed.push((waiting.index, error));
        }
    }
}

fn incomplete() -> RecorderError {
    RecorderError::InvalidData {
        reason: "the recorder sent less than the recording has".into(),
    }
}
