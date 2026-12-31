//! The key packets, which are not encrypted, and the cipher of a session.

use aes_gcm::Aes256Gcm;
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use recorders_core::{RecorderError, Result};
use rsa::{
    PrivateKey,
    pkcs8::{EncodePublicKey, LineEnding},
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::{
    invalid,
    wire::{u16_at, u32_at},
};

/// A packet with a part of the serial's signature.
pub const SIGNATURE: u16 = 0xfe10;
/// The recorder accepts the signature and wants the public key.
pub const KEY_WANTED: u16 = 0xfe11;
/// A packet with a part of the public key, or of the session keys.
pub const KEYS: u16 = 0xfe12;
const PART: usize = 100;
/// The recorder's limit for the public key as PEM text.
const MAX_PUBLIC_KEY: usize = 507;
const MARKER: &[u8] = b"PLAUD.AI";
const SECRETS: usize = 32 + 12 + 12;

/// One packet of the key exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPacket<'a> {
    /// What the packets carry.
    pub kind: u16,
    /// How many packets there are.
    pub total: u8,
    /// The position of this one.
    pub index: u8,
    /// At most 100 bytes.
    pub data: &'a [u8],
}

impl<'a> KeyPacket<'a> {
    /// Reads a packet.
    pub fn read(packet: &'a [u8]) -> Option<Self> {
        (packet.len() >= 4 && packet[3] < packet[2]).then(|| Self {
            kind: u16_at(packet, 0),
            total: packet[2],
            index: packet[3],
            data: &packet[4..],
        })
    }

    /// Splits `data` into packets. Fails when it is empty or needs over 255.
    pub fn split(kind: u16, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let total = u8::try_from(data.len().div_ceil(PART))
            .ok()
            .filter(|total| *total > 0)
            .ok_or_else(|| invalid(format!("cannot send {} key bytes", data.len())))?;
        let [low, high] = kind.to_le_bytes();
        let packets = data.chunks(PART).zip(0..total);
        Ok(packets
            .map(|(part, index)| [&[low, high, total, index], part].concat())
            .collect())
    }

    /// Joins packets that arrived in any order.
    pub fn join(packets: &'a [Vec<u8>]) -> Result<Vec<u8>> {
        let mut parts: Vec<_> = packets.iter().filter_map(|p| Self::read(p)).collect();
        parts.sort_unstable_by_key(|part| part.index);
        let whole = parts.len() == packets.len()
            && parts.iter().enumerate().all(|(index, part)| {
                usize::from(part.index) == index
                    && usize::from(part.total) == parts.len()
                    && part.kind == parts[0].kind
            });
        if !whole {
            return Err(invalid("a key packet is missing or damaged"));
        }
        Ok(parts.iter().flat_map(|part| part.data).copied().collect())
    }
}

/// The packets that answer [`KEY_WANTED`].
pub(crate) fn public_key(key: &PrivateKey) -> Result<Vec<Vec<u8>>> {
    let pem = key
        .as_public_key()
        .to_public_key_pem(LineEnding::LF)
        .ok()
        .filter(|pem| pem.len() <= MAX_PUBLIC_KEY)
        .ok_or_else(|| invalid("the account's public key does not fit the recorder"))?;
    KeyPacket::split(KEYS, pem.as_bytes())
}

/// The key, nonce, and associated data of one session.
#[derive(Clone, ZeroizeOnDrop)]
pub struct Secrets([u8; SECRETS]);

impl Secrets {
    /// Takes 32 key bytes, 12 nonce bytes, and 12 associated bytes.
    #[cfg(feature = "_testing")]
    pub fn new(bytes: [u8; SECRETS]) -> Self {
        Self(bytes)
    }

    // The protocol keeps one nonce for the whole session.
    fn seal<C: Aead + KeyInit>(&self, data: &[u8]) -> Result<Vec<u8>> {
        C::new_from_slice(&self.0[..32])
            .ok()
            .zip(self.0[32..44].try_into().ok())
            .and_then(|(cipher, nonce)| cipher.encrypt(nonce, self.payload(data)).ok())
            .ok_or_else(|| invalid("the frame cannot be encrypted"))
    }

    fn open<C: Aead + KeyInit>(&self, data: &[u8]) -> Option<Vec<u8>> {
        let cipher = C::new_from_slice(&self.0[..32]).ok()?;
        let nonce = self.0[32..44].try_into().ok()?;
        cipher.decrypt(nonce, self.payload(data)).ok()
    }

    fn payload<'a>(&'a self, msg: &'a [u8]) -> Payload<'a, 'a> {
        Payload {
            msg,
            aad: &self.0[44..],
        }
    }

    /// Opens what the recorder sends as [`KEYS`]. A wrong private key fails
    /// with `Unauthorized`.
    pub(crate) fn unwrap(envelope: &[u8], key: &PrivateKey) -> Result<Self> {
        let plain = key.pkcs1v15_decrypt(envelope).map(Zeroizing::new);
        let plain = plain.map_err(|_| RecorderError::Unauthorized)?;
        let (secrets, marker) = plain
            .split_first_chunk::<SECRETS>()
            .ok_or(RecorderError::Unauthorized)?;
        let secrets = Self(*secrets);
        match secrets.open::<ChaCha20Poly1305>(marker) {
            Some(marker) if marker == MARKER => Ok(secrets),
            _ => Err(RecorderError::Unauthorized),
        }
    }

    /// Builds the plain text of [`KEYS`], which the recorder encrypts with the
    /// public key.
    #[cfg(feature = "_testing")]
    pub fn envelope(&self) -> Result<Vec<u8>> {
        Ok([self.0.as_slice(), &self.seal::<ChaCha20Poly1305>(MARKER)?].concat())
    }
}

#[derive(Clone, Copy)]
enum Transport {
    Bluetooth,
    Wifi,
}

/// Encrypts and decrypts the frames of one session.
pub struct Cipher {
    secrets: Secrets,
    transport: Transport,
    sent: u32,
    received: Option<u32>,
}

impl Cipher {
    /// Starts a session.
    pub fn new(secrets: Secrets) -> Self {
        Self {
            secrets,
            transport: Transport::Bluetooth,
            sent: 1,
            received: None,
        }
    }

    /// Starts a Wi-Fi connection of the same session. It has the same secrets,
    /// AES-256-GCM instead of ChaCha20-Poly1305, and its own packet numbers.
    pub fn for_wifi(&self) -> Self {
        Self {
            transport: Transport::Wifi,
            ..Self::new(self.secrets.clone())
        }
    }

    /// Encrypts the next frame. The first one has the number 2.
    pub fn seal(&mut self, frame: &[u8]) -> Result<Vec<u8>> {
        self.sent = self
            .sent
            .checked_add(1)
            .ok_or_else(|| invalid("the session ran out of packet numbers"))?;
        let plain = [&self.sent.to_le_bytes(), frame].concat();
        match self.transport {
            Transport::Bluetooth => self.secrets.seal::<ChaCha20Poly1305>(&plain),
            Transport::Wifi => self.secrets.seal::<Aes256Gcm>(&plain),
        }
    }

    /// Decrypts a frame. Returns `None` for a damaged or repeated packet, and
    /// for a late packet of the key exchange.
    pub fn open(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let plain = match self.transport {
            Transport::Bluetooth => self.secrets.open::<ChaCha20Poly1305>(packet),
            Transport::Wifi => self.secrets.open::<Aes256Gcm>(packet),
        };
        let mut plain = plain.filter(|plain| plain.len() >= 4)?;
        let number = u32_at(&plain, 0);
        if self.received.is_some_and(|last| number <= last) {
            return None;
        }
        self.received = Some(number);
        plain.drain(..4);
        Some(plain)
    }
}
