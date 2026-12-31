# Plaud Note Pro: recording files

A recording is an encrypted Ogg Opus file behind a header of 512 bytes. All integers are little-endian.

| Offset | Type | Meaning |
| --- | --- | --- |
| 0x00 | 8 bytes | `PLAUD.AI` |
| 0x08 | u16 | Version, 1 |
| 0x0A | u16 | Size of the header, 512 |
| 0x0C | u32 | CRC-16/CCITT-FALSE of the bytes 0x10 to 0x1FF |
| 0x10 | 32 bytes | Account id |
| 0x80 | u32 | First block counter of the cipher |
| 0x84 | 12 bytes | Nonce |
| 0x90 | u32 | Segment size, 0 for one continuous stream |
| 0x100 | 256 bytes | Audio key, encrypted with the account's public key (RSA, PKCS#1 v1.5) |

1. Decrypt the audio key with the account's private key. It has 32 bytes.
2. Decrypt everything after the header with ChaCha20, the nonce, and the block counter. With a segment size, start again at the first counter for each segment.

## Checks

The recorder lists the size of a recording but no checksum, and ChaCha20 does not notice damage. The driver therefore accepts a download only when all of these hold:

- Every part continues the file, and the size is the listed one.
- The CRC of the header matches.
- Every Ogg page has a valid checksum.
- The first Opus stream has valid headers, complete packets, and at least one packet of audio.

A failed check gives `InvalidData`, and the next download starts over. A key that does not open the header gives `Unauthorized`, and the download stays on disk for the right account. RSA decryption with the wrong key returns random bytes instead of an error. In about 1 of 245 cases they have the right length, and a wrong key then looks like damage.

## Comparing a retained source file

Call `download.copy().source_digest()` and compare `sha256_hex` with the
lowercase SHA-256 of your independently saved recorder file. Match the recorder, recording ID and listed byte
count first. The driver hashes the entire file locally, from byte zero through
the last listed byte. For an encrypted file this includes the 512-byte header and encrypted payload,
including any prefix saved before an interruption. Transport frames and the
converted Ogg file are outside that calculation.

For a plain Ogg source the digest covers the original stream before filtering.
A cached copy from an older driver can return `None`. To obtain a digest,
download into an empty directory while the recording is still on the recorder.
New filenames include the source digest. Keep the download directory under
your control. The filename check detects accidental changes but cannot
authenticate a file supplied by someone else.

The recorder supplies no SHA-256. A match means the two files contain the
same bytes. The digest alone cannot authorize deletion. Keep the verified
copy and its local output file. The driver checks that file again before
deleting the original.

## Audio

The audio is mono Opus in packets of 20 ms. The last granule position divided by 48,000 is the length in seconds. Page numbers can have gaps after a pause.

The file can have a second logical stream without audio. Some Android decoders fail on such a file, so the driver returns a file with only the audio stream. Its pages are unchanged.

## Live audio

A growing recording has the same layout. The driver decrypts it in order, checks each page, and returns the packets of each page as an Ogg Opus file of its own. On a Note Pro each has 18 packets, or 0.36 seconds. Do not join the files byte by byte: many players stop after the first one. A gap or a damaged page ends the live audio with an error and leaves the recording alone. Download the recording afterwards to get the complete file.
