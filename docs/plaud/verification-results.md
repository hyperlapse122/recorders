# Plaud Note Pro: verification results

This page separates what a recorder did from what only a simulation did. The observations come from three earlier setups that spoke the same protocol. **The code in this repository has not run against a physical recorder yet.** Its tests use the simulator in `testing/plaud-simulator`, and up to the check of the signature the [real firmware on an emulated board](firmware.md#results).

## Physical recorder, December 27, 2026

One registered Note Pro with firmware V67585 and protocol 20, used from a Mac, one Android phone, and one iPhone. Empty cells were not tested.

| Feature | Mac | Android | iPhone |
| --- | --- | --- | --- |
| Advertisement, key exchange, account | Passed | Passed | Passed |
| State, battery, firmware, storage | Passed | Passed | Passed |
| Start, pause, resume, stop | Passed | Passed | Passed |
| Events of the button | Passed | | |
| List, with a new recording | Passed | Passed | Passed |
| Download | Passed | Passed | Passed |
| Continuous offsets, size, and page checksums of a download | Passed | | |
| Playback or decoding | Passed | Passed | Passed |
| Disconnect | Passed | Passed | Passed |
| Connect again | Passed | Passed | |
| Restore the account after a restart | | Passed | Passed |

Three connections in a row worked from the Mac. Playback means that the position advanced or that ffmpeg decoded the file. Nobody rated the sound.

What this run settled:

- The replies to commands 3 and 23 have at least 16 and 13 bytes. The recorder worked with a client that rejects shorter ones.
- A downloaded file had a second Ogg stream. Android failed to prepare or to decode files with two streams. Files with only the audio stream played on both phones.
- The notify characteristic does not have the read property.
- One scan missed the recorder until its owner used it. Sleep or another connected phone can be the reason.

Not tested on a physical recorder: writing settings, the name, deletion, registration, Find My, USB disk, live audio, recovery after a lost link or an interrupted download, lost replies, and other firmware.

## Firmware V67585 on an emulated board, December 30, 2026

The unmodified application of the recorder ran on emulated hardware, with a replacement for the ROM of the chip and without a real radio, microphone, or Wi-Fi. The replies came from the application.

| Feature | Result |
| --- | --- |
| Advertisement with the stored serial number | Passed |
| A signature that the account service did not make | The application closes the link |
| Session with the owner's account: status, recording, pause, button, list, download, deletion, name, charger, connect again | Passed |
| Live audio | Passed |
| Recovery after a lost link | Passed |
| 45 recordings in one session | Passed |

The application reads the battery every 30 seconds, so an event about it can be late. The board does not reproduce the timing of a radio.

On December 31, 2026 the driver of this repository found this recorder, was refused with a signature that the account service did not make, and got no reply from a halted processor. The session with the owner's account did not run again. See [Results](firmware.md#results).

## Account service, December 30, 2026

An owner's session went from the global origin to a regional one, as [Account](account.md) describes. The firmware lookup with the installed build V67585 returned V67585 again.

## Simulator

The tests of `recorders-plaud` drive the driver through the public API against the simulator. They cover what the physical runs did not: lost, repeated, and damaged packets, silence, lost replies, a lost link, a wrong key, a refused registration, the button during a download, and settings. The simulator shares the wire codecs with the driver. Fixed byte vectors check these codecs on their own.

The simulator proves how the driver reacts. It does not prove that a recorder behaves like it.
