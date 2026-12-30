//! The unmodified application of a Plaud Note Pro, on an emulated board.
//!
//! [`Board`] boots a local copy of the V67585 update in Renode and is the
//! Bluetooth of `recorders-core`, so that the driver talks to the real firmware
//! in process. Give the client the clock of the board, because the board can
//! run many times slower than real time. `docs/plaud/firmware.md` says how to
//! get the file, and what the board models.

mod bluetooth;
mod board;
mod channel;
mod note_pro;
mod renode;
mod sound;

pub use board::{Board, Options, Screen};
