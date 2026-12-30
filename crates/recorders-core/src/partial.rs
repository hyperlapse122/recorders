use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use crate::{Context, Event, RecorderError, Recording, Result, copy::storage};

/// The local file that a download fills, including what an earlier attempt
/// left in it.
///
/// A driver starts at [`offset`](Self::offset) and hands over every piece that
/// arrives. The core keeps the file, reports the progress, and checks the CRC-32.
pub struct Partial {
    context: Context,
    file: File,
    id: String,
    offset: u64,
    total: u64,
    contradicted: bool,
}

impl Partial {
    pub(crate) fn open(context: Context, path: &Path, recording: &Recording) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(storage)?;
        let mut offset = file.metadata().map_err(storage)?.len();
        if offset > recording.bytes {
            file.set_len(0).map_err(storage)?;
            offset = 0;
        }
        Ok(Self {
            context,
            file,
            id: recording.id.clone(),
            offset,
            total: recording.bytes,
            contradicted: false,
        })
    }

    /// The number of bytes in the file, and the position of the next one.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The size of the recording.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Whether every byte arrived.
    pub fn is_complete(&self) -> bool {
        self.offset == self.total
    }

    /// Stores `data`, which the recorder keeps at `position`.
    ///
    /// Recorders that send whole packets repeat bytes when a download resumes.
    /// Those are compared with the file and skipped. Fails with `InvalidData`
    /// when they differ, when bytes are missing in between, or when there are
    /// more than the recording has.
    pub fn write(&mut self, position: u64, data: &[u8]) -> Result<()> {
        let invalid = |reason: &str| RecorderError::InvalidData {
            reason: reason.into(),
        };
        if position > self.offset {
            return Err(invalid("the recorder skipped a part of the recording"));
        }
        if data.len() as u64 > self.total - position {
            return Err(invalid("the recorder sent more than the recording has"));
        }
        let repeated = data.len().min((self.offset - position) as usize);
        let (repeated, new) = data.split_at(repeated);
        if !repeated.is_empty() {
            let mut stored = vec![0; repeated.len()];
            self.file
                .seek(SeekFrom::Start(position))
                .and_then(|_| self.file.read_exact(&mut stored))
                .map_err(storage)?;
            if stored != repeated {
                self.contradicted = true;
                return Err(invalid("the recording differs from the partial file"));
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.file
            .seek(SeekFrom::Start(self.offset))
            .and_then(|_| self.file.write_all(new))
            .map_err(storage)?;
        self.offset += new.len() as u64;
        self.context.emit(Event::DownloadProgress {
            id: self.id.clone(),
            bytes: self.offset,
            total_bytes: self.total,
        });
        Ok(())
    }

    /// Makes the bytes durable. Returns whether they can be continued.
    pub(crate) fn close(self) -> Result<bool> {
        self.file.sync_all().map_err(storage)?;
        Ok(!self.contradicted)
    }
}
