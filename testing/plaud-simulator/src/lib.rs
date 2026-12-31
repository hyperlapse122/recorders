//! A simulated Plaud Note Pro and a simulated Plaud account service.
//!
//! - [`NotePro`] is the recorder. It knows bytes and times, but no Bluetooth
//!   API, so that other hosts can put it behind their own transport.
//! - [`Air`] connects one to `recorders-core`, on the clock of the client. Its
//!   Wi-Fi is a TCP connection on this computer.
//! - [`Cloud`] answers the requests of an account.
//!
//! All audio is synthetic silence.

mod air;
mod cloud;
mod link;
mod note_pro;
mod socket;
mod storage;

pub use air::{Air, Network};
pub use cloud::{Cloud, Reply, key_pair};
pub use note_pro::{CommandFault, FileFault, NotePro, Options, Received, WifiFault};

/// Random bytes for keys and nonces.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    #[expect(clippy::expect_used, reason = "a simulator cannot go on without keys")]
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    bytes
}
