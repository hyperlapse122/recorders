//! A simulated Genspark SecondBrain Note.
//!
//! [`Note`] is the recorder itself. It has no threads, sockets, or clock, and
//! does not use the driver's codecs, so a mistake in one of them shows. An
//! emulator can put it behind any transport. [`AccessPoint`] serves its files
//! over a real TCP socket. [`Simulator`] connects both to the platform traits
//! of `recorders-core`.
//!
//! Everything here is made up: the keys, the address, and the audio, which is a
//! synthetic tone.

mod model;
mod platform;
mod wifi;

pub use model::{
    Action, Entry, Faults, Keys, Note, Options, Pause, Stored, TEST_AES_KEY_HEX, TEST_APP_KEY,
    TEST_PASSWORD, TEST_SSID, tone,
};
pub use platform::{Network, Simulator};
pub use wifi::AccessPoint;
