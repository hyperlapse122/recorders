//! One connection: the key exchange, then encrypted frames.

use recorders_plaud::testing::{Cipher, KEY_WANTED, KEYS, KeyPacket, SIGNATURE, Secrets};
use rsa::{PublicKey, pkcs1::DecodeRsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};

const PART: usize = 100;
const MAX_PUBLIC_KEY: usize = 507;

enum Phase {
    Signature,
    PublicKey,
    Encrypted { cipher: Box<Cipher>, key: PublicKey },
}

pub(crate) struct Link {
    phase: Phase,
    parts: Vec<Option<Vec<u8>>>,
    /// The recorder accepted the account.
    pub(crate) is_open: bool,
    /// Notifications for the phone.
    pub(crate) sent: Vec<Vec<u8>>,
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Signature,
            parts: Vec::new(),
            is_open: false,
            sent: Vec::new(),
        }
    }

    /// The public key of the phone, after the key exchange.
    pub(crate) fn key(&self) -> Option<&PublicKey> {
        match &self.phase {
            Phase::Encrypted { key, .. } => Some(key),
            _ => None,
        }
    }

    /// The keys of this session, for a Wi-Fi connection.
    pub(crate) fn wifi_cipher(&self) -> Option<Cipher> {
        match &self.phase {
            Phase::Encrypted { cipher, .. } => Some(cipher.for_wifi()),
            _ => None,
        }
    }

    /// Takes one value that the phone wrote. Returns a decrypted frame.
    pub(crate) fn receive(&mut self, packet: &[u8], known: Option<&PublicKey>) -> Option<Vec<u8>> {
        match &mut self.phase {
            Phase::Encrypted { cipher, .. } => return cipher.open(packet),
            Phase::Signature => {
                self.join(SIGNATURE, packet)?;
                if let Some(key) = known {
                    self.send_keys(key.clone());
                } else {
                    let [low, high] = KEY_WANTED.to_le_bytes();
                    self.sent.push(vec![low, high, 0]);
                    self.phase = Phase::PublicKey;
                }
            }
            Phase::PublicKey => {
                let pem = self.join(KEYS, packet)?;
                let pem = std::str::from_utf8(&pem).ok()?.trim();
                let key = PublicKey::from_public_key_pem(pem).ok();
                let key = key.or_else(|| PublicKey::from_pkcs1_pem(pem).ok())?;
                if key.size() == 256 {
                    self.send_keys(key);
                }
            }
        }
        None
    }

    /// Collects packets in any order. Returns their data when all are there.
    fn join(&mut self, kind: u16, packet: &[u8]) -> Option<Vec<u8>> {
        let part = KeyPacket::read(packet)?;
        let total = usize::from(part.total);
        let is_valid = part.kind == kind
            && (1..=PART).contains(&part.data.len())
            && (self.parts.is_empty() || self.parts.len() == total);
        if !is_valid {
            return None;
        }
        self.parts.resize(total, None);
        self.parts[usize::from(part.index)] = Some(part.data.to_vec());
        if self.parts.iter().any(Option::is_none) {
            return None;
        }
        let data: Vec<u8> = self.parts.drain(..).flatten().flatten().collect();
        (kind != KEYS || data.len() <= MAX_PUBLIC_KEY).then_some(data)
    }

    fn send_keys(&mut self, key: PublicKey) {
        let secrets = Secrets::new(crate::random());
        let packets = secrets
            .envelope()
            .ok()
            .and_then(|envelope| key.pkcs1v15_encrypt(&envelope).ok())
            .and_then(|envelope| KeyPacket::split(KEYS, &envelope).ok());
        self.sent.extend(packets.unwrap_or_default());
        let cipher = Box::new(Cipher::new(secrets));
        self.phase = Phase::Encrypted { cipher, key };
    }

    pub(crate) fn send(&mut self, frame: &[u8]) {
        if let Phase::Encrypted { cipher, .. } = &mut self.phase
            && self.is_open
            && let Ok(packet) = cipher.seal(frame)
        {
            self.sent.push(packet);
        }
    }
}
