//! The Fernet envelope that some replies of the account service arrive in: a
//! version byte, a time, a nonce, AES-128-CBC data, and an HMAC-SHA256.

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use hmac::{Hmac, KeyInit, Mac};
use recorders_core::{RecorderError, Result};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use super::decode_base64;
use crate::invalid;

const VERSION: u8 = 0x80;
const NONCE: std::ops::Range<usize> = 9..25;
const MAC: usize = 32;

/// The key that the application supplies for encrypted replies.
#[derive(Clone)]
pub(super) struct ResponseKey([u8; 32]);

impl Drop for ResponseKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl ResponseKey {
    /// Reads 32 bytes in base64url.
    pub(super) fn parse(text: &str) -> Result<Self> {
        decode_base64(text)
            .map(Zeroizing::new)
            .and_then(|key| Some(Self(key.as_slice().try_into().ok()?)))
            .ok_or_else(|| RecorderError::InvalidInput {
                reason: "the response key is not 32 bytes in base64url".into(),
            })
    }

    /// Opens a token. The time in it is not checked.
    pub(super) fn open(&self, token: &str) -> Result<Zeroizing<Vec<u8>>> {
        let open = || {
            let token = decode_base64(token)?;
            let (signed, mac) = token.split_at_checked(token.len().checked_sub(MAC)?)?;
            let mut expected = Hmac::<Sha256>::new_from_slice(&self.0[..16]).ok()?;
            expected.update(signed);
            expected.verify_slice(mac).ok()?;
            if signed.first() != Some(&VERSION) {
                return None;
            }
            cbc::Decryptor::<Aes128>::new_from_slices(&self.0[16..], signed.get(NONCE)?)
                .ok()?
                .decrypt_padded_vec::<Pkcs7>(signed.get(NONCE.end..)?)
                .ok()
        };
        open()
            .map(Zeroizing::new)
            .ok_or_else(|| invalid("the response key does not open the reply"))
    }
}
