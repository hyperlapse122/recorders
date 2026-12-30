use std::{collections::VecDeque, time::Duration};

use recorders_core::{Operation, Partial, RecorderError, Result};

use crate::{
    session::{PlaudSession, refused},
    wire::{self, FilePacket},
};

const START_LIMIT: Duration = Duration::from_secs(5);
/// The longest silence during a transfer.
pub(crate) const DATA_LIMIT: Duration = Duration::from_secs(10);
const STOP_LIMIT: Duration = Duration::from_secs(3);

/// A running download.
pub(crate) struct Transfer {
    id: u32,
    pending: VecDeque<FilePacket>,
}

impl Transfer {
    pub(crate) fn take(&mut self, packet: FilePacket) {
        let is_ours = match &packet {
            FilePacket::Data { id, .. } | FilePacket::Done { id } => *id == self.id,
            FilePacket::End { .. } => true,
        };
        if is_ours {
            self.pending.push_back(packet);
        }
    }
}

impl PlaudSession {
    /// Asks for a recording from `start` on. An `end` of zero follows an active
    /// recording. Whatever a previous transfer left arrives before the reply.
    pub(crate) async fn start_transfer(
        &mut self,
        operation: &Operation,
        id: u32,
        start: u32,
        end: u32,
    ) -> Result<()> {
        let payload = wire::fetch(id, start, end);
        let (_, status) = self
            .ask_about(operation, START_LIMIT, &wire::FETCH, id, &payload)
            .await?;
        match status {
            0 => Ok(()),
            _ => Err(refused("the recorder does not send this recording")),
        }
    }

    /// Ends a transfer. The recorder needs this after every one, also after a
    /// complete one. Without an answer, it is over all the same.
    pub(crate) async fn stop_transfer(&mut self, operation: &Operation) -> Result<()> {
        let operation = operation.wind_down();
        let stopped = self
            .ask_within(&operation, STOP_LIMIT, &wire::STOP_FETCH, &[], |_| true)
            .await;
        match stopped {
            Err(RecorderError::NoReply) => Ok(()),
            stopped => stopped,
        }
    }

    pub(crate) async fn download(
        &mut self,
        id: u32,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        // The size comes from the list, which has 32-bit sizes.
        let (start, end) = (partial.offset() as u32, partial.total() as u32);
        self.finish_live(operation).await?;
        // The reply decides whether there is something to stop.
        self.start_transfer(&operation.wind_down(), id, start, end)
            .await?;
        self.transfer = Some(Transfer {
            id,
            pending: VecDeque::new(),
        });
        let received = self.receive_file(partial, operation).await;
        self.transfer = None;
        let stopped = self.stop_transfer(operation).await;
        match received {
            // The reason, a new recording, follows the end of the transfer.
            Err(RecorderError::Refused { .. }) if self.active().is_some() => {
                Err(RecorderError::Busy)
            }
            Err(error) => Err(error),
            Ok(()) => stopped,
        }
    }

    async fn receive_file(&mut self, partial: &mut Partial, operation: &Operation) -> Result<()> {
        let mut deadline = self.context.now() + DATA_LIMIT;
        let mut has_ended = false;
        loop {
            while let Some(packet) = self.transfer.as_mut().and_then(|t| t.pending.pop_front()) {
                match packet {
                    FilePacket::Data { offset, data, .. } => {
                        partial.write(offset.into(), &data)?;
                        deadline = self.context.now() + DATA_LIMIT;
                    }
                    FilePacket::End { complete: true } => has_ended = true,
                    // The core notices when something is missing.
                    FilePacket::Done { .. } => return Ok(()),
                    FilePacket::End { complete: false } => {
                        return Err(refused("the recorder stopped the transfer"));
                    }
                }
            }
            let frame = self.receive(operation, Some(deadline)).await?;
            match frame {
                Some(frame) => self.handle(&frame).await?,
                // Only the last message was lost.
                None if has_ended && partial.is_complete() => return Ok(()),
                None => return Err(RecorderError::NoReply),
            }
        }
    }
}
