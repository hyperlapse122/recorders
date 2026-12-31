#![doc = include_str!("../README.md")]
#![cfg_attr(not(feature = "_testing"), allow(unreachable_pub))]

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod account;
mod advertisement;
mod audio;
mod driver;
mod key_exchange;
mod live;
mod ogg;
mod pdu;
mod recorder;
mod session;
mod transfer;
mod wifi;
mod wire;

pub use account::{PlaudAccount, plaud_restore_account, plaud_sign_in};
pub use driver::plaud_driver;
pub use live::PlaudLiveAudio;
pub use recorder::{PlaudBatteryMode, PlaudFindMy, PlaudRecorder, PlaudSettings, plaud_recorder};

/// The product name.
const MODEL: &str = "Plaud Note Pro";

fn invalid(reason: impl Into<String>) -> recorders_core::RecorderError {
    recorders_core::RecorderError::InvalidData {
        reason: reason.into(),
    }
}

/// The wire codecs and the recording encryption, for simulators of the recorder
/// and of the account service.
///
/// **Semantic versioning does not cover this module.** It can change in any
/// release.
#[cfg(feature = "_testing")]
#[doc(hidden)]
pub mod testing {
    pub use crate::{
        account::{Http, Request, Response, restore_with, sign_in_with},
        advertisement::{Advertised, COMPANY},
        audio::{HEADER, LiveDecoder, Seal, Stream, decode},
        driver::driver_listening_on,
        key_exchange::{Cipher, KEY_WANTED, KEYS, KeyPacket, SIGNATURE, Secrets},
        ogg::{encode, silence},
    };

    /// Commands, replies, and file packets.
    pub mod wire {
        pub use crate::wire::*;
    }

    /// The messages of a Wi-Fi transfer.
    pub mod pdu {
        pub use crate::pdu::*;
    }
}
