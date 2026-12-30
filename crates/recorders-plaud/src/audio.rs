//! The recording file: a 512-byte header, then an encrypted Ogg Opus file.

use chacha20::{
    ChaCha20,
    cipher::{KeyIvInit, StreamCipher, StreamCipherSeek},
};
use recorders_core::{RecorderError, Result};
use rsa::{PrivateKey, traits::PublicKeyParts};
use zeroize::Zeroizing;

use crate::{
    invalid,
    ogg::{self, LiveOgg},
    wire::{u16_at, u32_at},
};

const MAGIC: &[u8; 8] = b"PLAUD.AI";
/// The size of the header.
pub const HEADER: usize = 512;
const WRAPPED_KEY: usize = 0x100;

/// CRC-16/CCITT-FALSE.
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xffff, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| {
            (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 }
        })
    })
}

/// The key stream of the audio. It starts over at each segment.
pub struct Stream {
    cipher: ChaCha20,
    start: u64,
    /// Zero for one endless segment.
    segment: usize,
    position: usize,
}

impl Stream {
    /// `counter` is the number of the first 64-byte block.
    pub fn new(key: &[u8; 32], nonce: &[u8; 12], counter: u32, segment: u32) -> Self {
        Self {
            cipher: ChaCha20::new(key.into(), nonce.into()),
            start: u64::from(counter) * 64,
            segment: segment as usize,
            position: 0,
        }
    }

    /// Reads a header. A header that is intact but not for this key fails with
    /// `Unauthorized`.
    fn open(header: &[u8], key: &PrivateKey) -> Result<Self> {
        if header.len() < HEADER || !header.starts_with(MAGIC) {
            return Err(invalid("the recording header is incomplete"));
        }
        if usize::from(u16_at(header, 10)) != HEADER {
            return Err(invalid("the recording header has an unknown size"));
        }
        if u32_at(header, 0x0c) != u32::from(crc16(&header[0x10..HEADER])) {
            return Err(invalid("the recording header is damaged"));
        }
        let audio_key = (key.size() == HEADER - WRAPPED_KEY)
            .then(|| key.pkcs1v15_decrypt(&header[WRAPPED_KEY..HEADER]).ok())
            .flatten()
            .map(Zeroizing::new)
            .ok_or(RecorderError::Unauthorized)?;
        let audio_key = audio_key.as_slice().try_into();
        let audio_key = audio_key.map_err(|_| RecorderError::Unauthorized)?;
        let mut nonce = [0; 12];
        nonce.copy_from_slice(&header[0x84..0x90]);
        let (counter, segment) = (u32_at(header, 0x80), u32_at(header, 0x90));
        Ok(Self::new(audio_key, &nonce, counter, segment))
    }

    /// Encrypts or decrypts the bytes that follow the previous ones.
    pub fn apply(&mut self, mut data: &mut [u8]) -> Result<()> {
        while !data.is_empty() {
            let length = match self.segment {
                0 => data.len(),
                segment => data.len().min(segment - self.position),
            };
            let (part, rest) = data.split_at_mut(length);
            if self.position == 0 {
                self.cipher.try_seek(self.start).map_err(too_long)?;
            }
            self.cipher.try_apply_keystream(part).map_err(too_long)?;
            self.position += length;
            if self.position == self.segment {
                self.position = 0;
            }
            data = rest;
        }
        Ok(())
    }
}

fn too_long<E>(_: E) -> RecorderError {
    invalid("the recording is longer than its cipher allows")
}

/// Checks a complete recording and returns a playable Ogg Opus file.
///
/// The recorder lists no checksum, and its cipher does not notice damage. The
/// CRC of the header and of every Ogg page are the only checks.
pub fn decode(mut file: Vec<u8>, key: &PrivateKey) -> Result<Vec<u8>> {
    if file.starts_with(b"OggS") {
        return ogg::playable(&file);
    }
    Stream::open(&file, key)?.apply(&mut file[HEADER..])?;
    ogg::playable(&file[HEADER..])
}

enum Input {
    Header(Vec<u8>),
    Plain,
    Encrypted(Box<Stream>),
}

/// Turns a growing recording into playable pieces.
pub struct LiveDecoder {
    key: PrivateKey,
    position: u32,
    input: Input,
    ogg: LiveOgg,
}

impl LiveDecoder {
    /// Expects the first byte of a recording.
    pub fn new(key: PrivateKey) -> Self {
        Self {
            key,
            position: 0,
            input: Input::Header(Vec::new()),
            ogg: LiveOgg::default(),
        }
    }

    /// Returns one Ogg Opus file for each page that `data` completes. After an
    /// error, the decoder is of no more use.
    pub fn push(&mut self, offset: u32, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        if offset != self.position {
            return Err(invalid("the recorder skipped a part of the recording"));
        }
        self.position = u32::try_from(data.len())
            .ok()
            .and_then(|length| offset.checked_add(length))
            .ok_or_else(|| invalid("the recording is too long"))?;
        let mut data = data.to_vec();
        let mut batches = Vec::new();
        if let Input::Header(header) = &mut self.input {
            header.append(&mut data);
            if header.len() < MAGIC.len() {
                return Ok(batches);
            }
            if header.starts_with(b"OggS") {
                data = std::mem::take(header);
                self.input = Input::Plain;
            } else if header.len() < HEADER && header.starts_with(MAGIC) {
                return Ok(batches);
            } else {
                let stream = Stream::open(header, &self.key)?;
                data = header.split_off(HEADER);
                self.input = Input::Encrypted(Box::new(stream));
            }
        }
        if let Input::Encrypted(stream) = &mut self.input {
            stream.apply(&mut data)?;
        }
        self.ogg.push(&data, &mut batches)?;
        Ok(batches)
    }
}

/// Encrypts recordings the way the recorder does.
#[cfg(feature = "_testing")]
pub struct Seal {
    header: [u8; HEADER],
    key: [u8; 32],
    nonce: [u8; 12],
}

#[cfg(feature = "_testing")]
impl Seal {
    /// Wraps `key` for the owner of `public`, a 2048-bit key. `counter` and
    /// `segment` are zero on the known recorder.
    pub fn new(
        account: &str,
        public: &rsa::PublicKey,
        key: [u8; 32],
        nonce: [u8; 12],
        (counter, segment): (u32, u32),
    ) -> Result<Self> {
        let wrapped = public
            .pkcs1v15_encrypt(&key)
            .ok()
            .filter(|wrapped| wrapped.len() == HEADER - WRAPPED_KEY)
            .ok_or_else(|| invalid("the recording key needs a 2048-bit RSA key"))?;
        let mut header = [0; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8] = 1;
        header[10..12].copy_from_slice(&(HEADER as u16).to_le_bytes());
        for (target, byte) in header[0x10..0x30].iter_mut().zip(account.bytes()) {
            *target = byte;
        }
        header[0x30..0x36].copy_from_slice(&[1, 0, 1, 0, 1, 0]);
        header[0x80..0x84].copy_from_slice(&counter.to_le_bytes());
        header[0x84..0x90].copy_from_slice(&nonce);
        header[0x90..0x94].copy_from_slice(&segment.to_le_bytes());
        header[WRAPPED_KEY..].copy_from_slice(&wrapped);
        let crc = u32::from(crc16(&header[0x10..]));
        header[0x0c..0x10].copy_from_slice(&crc.to_le_bytes());
        Ok(Self { header, key, nonce })
    }

    /// Returns the recording file for an Ogg Opus file.
    pub fn seal(&self, ogg: &[u8]) -> Result<Vec<u8>> {
        let mut file = [&self.header, ogg].concat();
        let (counter, segment) = (u32_at(&file, 0x80), u32_at(&file, 0x90));
        Stream::new(&self.key, &self.nonce, counter, segment).apply(&mut file[HEADER..])?;
        Ok(file)
    }
}
