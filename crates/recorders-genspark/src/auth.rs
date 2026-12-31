use std::{
    fmt,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use aes::{
    Aes128,
    cipher::{BlockCipherEncrypt, KeyInit},
};
use recorders_core::{RecorderError, Result};

use crate::advertised::Advertised;

/// What proves to a recorder that the application belongs to its owner.
///
/// The two keys are the manufacturer's. This crate does not contain them, and
/// the application has to supply its own copy.
// It is an object, not a record, so that neither Swift's `print` nor Kotlin's
// `toString` shows the keys.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct GensparkCredentials {
    owner_id: String,
    app_key: String,
    aes_key_hex: String,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl GensparkCredentials {
    /// Stores the credentials. [`genspark_driver`](crate::genspark_driver)
    /// checks them.
    ///
    /// `owner_id` is the application's name for the owner. The recorder never
    /// learns it. `app_key` has 16 printable ASCII characters, and
    /// `aes_key_hex` has 32 hexadecimal digits.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(owner_id: String, app_key: String, aes_key_hex: String) -> Arc<Self> {
        Arc::new(Self {
            owner_id,
            app_key,
            aes_key_hex,
        })
    }
}

impl fmt::Debug for GensparkCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GensparkCredentials")
            .finish_non_exhaustive()
    }
}

/// Checked credentials.
pub(crate) struct Keys {
    pub(crate) owner_id: String,
    app: [u8; 16],
    aes: [u8; 16],
}

fn invalid(reason: &str) -> RecorderError {
    RecorderError::InvalidInput {
        reason: reason.into(),
    }
}

impl Keys {
    pub(crate) fn new(credentials: &GensparkCredentials) -> Result<Self> {
        if credentials.owner_id.trim().is_empty() {
            return Err(invalid("the owner id is empty"));
        }
        let app = credentials
            .app_key
            .as_bytes()
            .try_into()
            .ok()
            .filter(|key: &[u8; 16]| key.iter().all(|byte| (b' '..=b'~').contains(byte)))
            .ok_or_else(|| invalid("the app key needs 16 printable ASCII characters"))?;
        Ok(Self {
            owner_id: credentials.owner_id.clone(),
            app,
            aes: parse_hex(&credentials.aes_key_hex)
                .ok_or_else(|| invalid("the AES key needs 32 hexadecimal digits"))?,
        })
    }

    /// The IV and one AES-128-CBC block without padding.
    fn packet(&self, iv: [u8; 16]) -> [u8; 32] {
        let mut block = self.app;
        for (value, mask) in block.iter_mut().zip(iv) {
            *value ^= mask;
        }
        Aes128::new(&self.aes.into()).encrypt_block((&mut block).into());
        let mut packet = [0; 32];
        packet[..16].copy_from_slice(&iv);
        packet[16..].copy_from_slice(&block);
        packet
    }

    /// The commands that open a session, in the order that the recorder expects.
    pub(crate) fn handshake(&self, recorder: &Advertised) -> Result<Vec<Vec<u8>>> {
        let mut commands = Vec::new();
        let setup = recorder.sku == "602";
        if setup {
            commands.push(b"*APP#switch#".to_vec());
        }
        commands.push(binary(b"*APP#appkey#", |iv| self.packet(iv))?);
        if setup || recorder.abilities & (1 << 27) != 0 {
            commands.push(binary(b"*APP#algkey#", |iv| iv)?);
        }
        if setup || recorder.abilities & (1 << 25) != 0 {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| invalid("the system clock is before 1970"))?;
            commands.push(format!("*APP#rtc#{}#", time.as_secs()).into_bytes());
        }
        commands.push(b"*APP#ostype#0#".to_vec());
        Ok(commands)
    }
}

fn parse_hex(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0; 16];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(key)
}

/// Builds a command with random bytes. The recorder reads it up to the first
/// `#`, so none may be in the payload.
fn binary<const N: usize>(name: &[u8], encode: impl Fn([u8; 16]) -> [u8; N]) -> Result<Vec<u8>> {
    let failed = |reason: String| RecorderError::Platform { reason };
    for _ in 0..64 {
        let mut iv = [0; 16];
        getrandom::fill(&mut iv).map_err(|error| failed(error.to_string()))?;
        let payload = encode(iv);
        if !payload.contains(&b'#') {
            return Ok([name, &payload, b"#"].concat());
        }
    }
    Err(failed("no usable random numbers".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(app: &str, aes: &str) -> Result<Keys> {
        Keys::new(&GensparkCredentials::new(
            "owner".into(),
            app.into(),
            aes.into(),
        ))
    }

    #[test]
    fn the_key_packet_matches_a_block_that_openssl_encrypted() {
        let keys = keys("0123456789abcdef", "000102030405060708090a0b0c0d0e0f").unwrap();
        let iv = std::array::from_fn(|index| 16 + index as u8);
        let packet = keys.packet(iv);
        assert_eq!(packet[..16], iv);
        assert_eq!(
            packet[16..],
            [
                0xeb, 0x9e, 0x5b, 0xa4, 0x1b, 0x90, 0x2d, 0xb8, 0x25, 0x29, 0x82, 0xaa, 0x1a, 0x23,
                0xf4, 0xbe
            ]
        );
        assert_eq!(
            keys.packet([1; 16])[16..],
            [
                0xbf, 0xcd, 0x1d, 0xf6, 0xfb, 0x6b, 0xa8, 0x23, 0x86, 0x57, 0x30, 0x81, 0x5f, 0x3c,
                0x8d, 0x21
            ]
        );
    }

    #[test]
    fn the_handshake_has_a_fixed_order_and_no_delimiter_in_its_payloads() {
        let keys = keys("0123456789abcdef", "000102030405060708090a0b0c0d0e0f").unwrap();
        let mut recorder = Advertised {
            serial: "02:00:00:00:00:01".into(),
            sku: "602".into(),
            protocol: 24,
            abilities: 0,
            registered: true,
        };
        for _ in 0..200 {
            let commands = keys.handshake(&recorder).unwrap();
            let names: Vec<_> = commands
                .iter()
                .map(|command| std::str::from_utf8(command.split(|b| *b == b'#').nth(1).unwrap()))
                .map(std::result::Result::unwrap)
                .collect();
            assert_eq!(names, ["switch", "appkey", "algkey", "rtc", "ostype"]);
            assert_eq!(commands[1].len(), 45);
            assert!(!commands[1][12..44].contains(&b'#'));
            assert!(!commands[2][12..28].contains(&b'#'));
        }
        recorder.sku = "700".into();
        assert_eq!(keys.handshake(&recorder).unwrap().len(), 2);
        recorder.abilities = 1 << 27 | 1 << 25;
        assert_eq!(keys.handshake(&recorder).unwrap().len(), 4);
    }
}
